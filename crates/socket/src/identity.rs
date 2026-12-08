//! Platform socket facts only. No route decisions, per-PID cache, or port-only attribution.
use std::net::SocketAddr;

pub async fn tcp(source: SocketAddr, target: SocketAddr) -> Option<String> {
    #[cfg(windows)]
    {
        use std::{
            sync::{Arc, OnceLock},
            time::Duration,
        };
        use tokio::sync::Semaphore;
        static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
        let permit = SLOTS
            .get_or_init(|| Arc::new(Semaphore::new(2)))
            .clone()
            .try_acquire_owned()
            .ok()?;
        tokio::time::timeout(
            Duration::from_millis(100),
            tokio::task::spawn_blocking(move || {
                // A timed-out OS call retains its permit until it really returns.
                let _permit = permit;
                windows::query(source, target)
            }),
        )
        .await
        .ok()?
        .ok()?
    }
    #[cfg(not(windows))]
    {
        let _ = (source, target);
        None
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use super::*;
    use std::{
        mem::size_of,
        time::{Instant, SystemTime, UNIX_EPOCH},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
            TCP_TABLE_OWNER_PID_ALL,
        },
        Networking::WinSock::{AF_INET, AF_INET6},
        System::Threading::{
            GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    };
    struct Process(HANDLE);
    impl Drop for Process {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    fn time(value: FILETIME) -> u64 {
        ((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64
    }
    fn owner(source: SocketAddr, target: SocketAddr) -> Option<u32> {
        let ipv6 = source.is_ipv6();
        if ipv6 != target.is_ipv6() || source.ip().is_unspecified() || target.ip().is_unspecified()
        {
            return None;
        }
        let family = if ipv6 { AF_INET6 } else { AF_INET } as u32;
        let mut bytes = 0u32;
        // The table is OS-owned input; bound it before allocation and allow one fill.
        if unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut bytes,
                0,
                family,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        } != ERROR_INSUFFICIENT_BUFFER
            || !(4..=1_048_576).contains(&bytes)
        {
            return None;
        }
        let mut storage = vec![0u32; (bytes as usize).div_ceil(4)];
        let capacity = storage.len() * 4;
        if unsafe {
            GetExtendedTcpTable(
                storage.as_mut_ptr().cast(),
                &mut bytes,
                0,
                family,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        } != 0
            || bytes as usize > capacity
            || bytes < 4
        {
            return None;
        }
        let row_size = if ipv6 {
            size_of::<MIB_TCP6ROW_OWNER_PID>()
        } else {
            size_of::<MIB_TCPROW_OWNER_PID>()
        };
        let count = storage[0] as usize;
        if count > (bytes as usize - 4) / row_size {
            return None;
        }
        let rows = storage.as_ptr().cast::<u8>();
        let mut result = None;
        for index in 0..count {
            // Bounds checked above; read_unaligned avoids depending on table ABI alignment.
            let pointer = unsafe { rows.add(4 + index * row_size) };
            let (local, remote, state, pid) = if ipv6 {
                let row = unsafe { pointer.cast::<MIB_TCP6ROW_OWNER_PID>().read_unaligned() };
                (
                    SocketAddr::V6(std::net::SocketAddrV6::new(
                        row.ucLocalAddr.into(),
                        u16::from_be(row.dwLocalPort as u16),
                        0,
                        row.dwLocalScopeId,
                    )),
                    SocketAddr::V6(std::net::SocketAddrV6::new(
                        row.ucRemoteAddr.into(),
                        u16::from_be(row.dwRemotePort as u16),
                        0,
                        row.dwRemoteScopeId,
                    )),
                    row.dwState,
                    row.dwOwningPid,
                )
            } else {
                let row = unsafe { pointer.cast::<MIB_TCPROW_OWNER_PID>().read_unaligned() };
                (
                    SocketAddr::from((
                        row.dwLocalAddr.to_ne_bytes(),
                        u16::from_be(row.dwLocalPort as u16),
                    )),
                    SocketAddr::from((
                        row.dwRemoteAddr.to_ne_bytes(),
                        u16::from_be(row.dwRemotePort as u16),
                    )),
                    row.dwState,
                    row.dwOwningPid,
                )
            };
            if local == source && remote == target && matches!(state, 3..=5) {
                if result.is_some() || pid == 0 {
                    return None;
                }
                result = Some(pid);
            }
        }
        result
    }
    pub(super) fn query(source: SocketAddr, target: SocketAddr) -> Option<String> {
        let deadline = Instant::now() + std::time::Duration::from_millis(90);
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_nanos()
            / 100
            + 116_444_736_000_000_000;
        let pid = owner(source, target)?;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let process = Process(handle);
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) }
            == 0
            || time(created) as u128 > at
        {
            return None;
        }
        let mut image = [0u16; 256];
        let mut length = image.len() as u32;
        if unsafe { QueryFullProcessImageNameW(process.0, 0, image.as_mut_ptr(), &mut length) } == 0
        {
            return None;
        }
        let image = String::from_utf16(image.get(..length as usize)?).ok()?;
        if image.is_empty()
            || image.len() > 256
            || image.chars().any(char::is_control)
            || Instant::now() >= deadline
            || owner(source, target) != Some(pid)
        {
            return None;
        }
        let mut status = 0;
        if unsafe { GetExitCodeProcess(process.0, &mut status) } == 0
            || status != 259
            || Instant::now() >= deadline
        {
            return None;
        }
        Some(image)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn full_tuple_lookup_resolves_current_process_and_unknown_stays_unknown() {
        for host in ["127.0.0.1:0", "[::1]:0"] {
            let listener = std::net::TcpListener::bind(host).expect("listener");
            let local = std::net::TcpStream::connect(listener.local_addr().expect("address"))
                .expect("connect");
            let (_remote, source) = listener.accept().expect("accept");
            let target = local.peer_addr().expect("target");
            let path = tcp(source, target).await.expect("process identity");
            assert_eq!(
                std::path::PathBuf::from(path),
                std::env::current_exe().expect("exe")
            );
            let mut unknown = source;
            unknown.set_port(0);
            assert!(tcp(unknown, target).await.is_none());
        }
    }
}
