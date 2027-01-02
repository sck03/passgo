//! Outbound socket ownership belongs to the platform, not wire protocols.
pub mod identity;
pub mod memory;

/// File identity and change time for validating optional on-disk indexes.
/// The stable Windows MetadataExt API exposes neither field yet.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn file_version(file: &std::fs::File) -> Option<[u64; 6]> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let mut id = BY_HANDLE_FILE_INFORMATION::default();
    let mut times = FILE_BASIC_INFO::default();
    let handle = file.as_raw_handle();
    // SAFETY: the borrowed File keeps the handle alive. Both output buffers
    // have the layout and length specified for the corresponding Win32 call.
    let valid = unsafe {
        GetFileInformationByHandle(handle, &mut id) != 0
            && GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&raw mut times).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            ) != 0
    };
    let index = (u64::from(id.nFileIndexHigh) << 32) | u64::from(id.nFileIndexLow);
    if !valid || index == 0 || times.ChangeTime <= 0 || times.ChangeTime % 10_000_000 == 0 {
        return None;
    }
    Some([
        u64::from(id.dwVolumeSerialNumber),
        index,
        (u64::from(id.nFileSizeHigh) << 32) | u64::from(id.nFileSizeLow),
        times.CreationTime as u64,
        times.LastWriteTime as u64,
        times.ChangeTime as u64,
    ])
}
use socket2::{Domain, Protocol, Socket, Type};
use std::{io, net::SocketAddr, sync::OnceLock};
static POLICY: OnceLock<u32> = OnceLock::new();

/// Called once by a host supervisor's child before any socket is created.
/// Linux value is SO_MARK; Windows value is a physical interface index.
pub fn configure_from_env() -> io::Result<()> {
    if let Some(value) = std::env::var_os("PASSGO_EGRESS") {
        let value = value
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|v| *v != 0)
            .ok_or(io::ErrorKind::InvalidInput)?;
        #[cfg(not(any(windows, target_os = "linux")))]
        return Err(io::ErrorKind::Unsupported.into());
        #[cfg(any(windows, target_os = "linux"))]
        POLICY
            .set(value)
            .map_err(|_| io::ErrorKind::AlreadyExists)?;
    }
    Ok(())
}
pub fn managed() -> bool {
    POLICY.get().is_some()
}
fn protect(socket: &Socket, ipv6: bool) -> io::Result<()> {
    let Some(value) = POLICY.get() else {
        return Ok(());
    };
    #[cfg(windows)]
    return windows::protect(socket, ipv6, *value);
    #[cfg(target_os = "linux")]
    {
        let _ = ipv6;
        socket.set_mark(*value)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (socket, ipv6, value);
        Err(io::ErrorKind::Unsupported.into())
    }
}
pub async fn tcp(addr: SocketAddr) -> io::Result<tokio::net::TcpStream> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    protect(&socket, addr.is_ipv6())?;
    // Windows can reject this option after an immediately completed connect.
    socket.set_tcp_nodelay(true)?;
    socket.set_nonblocking(true)?;
    let socket = tokio::net::TcpSocket::from_std_stream(socket.into());
    socket.connect(addr).await
}
pub fn udp_std(addr: SocketAddr) -> io::Result<std::net::UdpSocket> {
    let socket = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    protect(&socket, addr.is_ipv6())?;
    if addr.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    Ok(socket.into())
}
pub fn udp(peer: SocketAddr) -> io::Result<tokio::net::UdpSocket> {
    let bind = SocketAddr::new(
        if peer.is_ipv6() {
            std::net::Ipv6Addr::UNSPECIFIED.into()
        } else {
            std::net::Ipv4Addr::UNSPECIFIED.into()
        },
        0,
    );
    tokio::net::UdpSocket::from_std(udp_std(bind)?)
}
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use super::*;
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::*;
    pub fn protect(socket: &Socket, ipv6: bool, index: u32) -> io::Result<()> {
        let (level, option, value) = if ipv6 {
            (IPPROTO_IPV6, IPV6_UNICAST_IF, index)
        } else {
            (IPPROTO_IP, IP_UNICAST_IF, index.to_be())
        };
        // Winsock takes a 32-bit interface value. The socket and value live for the call.
        let result = unsafe {
            setsockopt(
                socket.as_raw_socket() as SOCKET,
                level,
                option,
                (&value as *const u32).cast(),
                4,
            )
        };
        if result == SOCKET_ERROR {
            Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }))
        } else {
            Ok(())
        }
    }
}
#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn outbound_factories_preserve_explicit_address_families() {
        for bind in ["127.0.0.1:0", "[::1]:0"] {
            let listener = tokio::net::TcpListener::bind(bind).await.expect("listener");
            let addr = listener.local_addr().expect("address");
            let tcp = super::tcp(addr).await.expect("connect");
            assert_eq!(tcp.peer_addr().expect("peer"), addr);
            let udp = super::udp(addr).expect("UDP");
            assert_eq!(udp.local_addr().expect("address").is_ipv6(), addr.is_ipv6());
        }
    }
}
