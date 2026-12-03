use netlink_sys::{Socket, SocketAddr, protocols::NETLINK_ROUTE};
use std::io;
use tokio::io::unix::AsyncFd;

pub struct Source(AsyncFd<Socket>);
impl Source {
    pub fn new() -> io::Result<Self> {
        let mut socket = Socket::new(NETLINK_ROUTE)?;
        let groups = libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV6_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_ROUTE;
        socket.bind(&SocketAddr::new(0, groups as u32))?;
        socket.set_non_blocking(true)?;
        // SAFETY: the owned Socket stays open with the same fd until AsyncFd drops it.
        #[allow(unsafe_code)]
        let fd = unsafe { AsyncFd::register_with_interest(socket, tokio::io::Interest::READABLE)? };
        Ok(Self(fd))
    }
    pub async fn next(&mut self) -> io::Result<()> {
        let mut buffer = [0; 8192];
        loop {
            let result = self.0.readable().await?.try_io(|fd| {
                fd.get_ref()
                    .recv_from(&mut &mut buffer[..], libc::MSG_TRUNC)
            });
            match result {
                Ok(Ok((n, from)))
                    if from.port_number() == 0 && (n > buffer.len() || relevant(&buffer[..n])) =>
                {
                    return Ok(());
                }
                Ok(Err(e)) if e.raw_os_error() == Some(libc::ENOBUFS) => return Ok(()),
                Ok(Err(e)) => return Err(e),
                _ => {}
            }
        }
    }
}
// Kernel multicast can batch aligned netlink records. Loss or truncation invalidates cached paths.
fn relevant(mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        if bytes.len() < 16 {
            return true;
        }
        let size = u32::from_ne_bytes(bytes[..4].try_into().expect("header")) as usize;
        if !(16..=bytes.len()).contains(&size) {
            return true;
        }
        let kind = u16::from_ne_bytes([bytes[4], bytes[5]]);
        if matches!(kind, libc::RTM_NEWADDR | libc::RTM_DELADDR)
            || i32::from(kind) == libc::NLMSG_OVERRUN
        {
            return true;
        }
        if matches!(kind, libc::RTM_NEWROUTE | libc::RTM_DELROUTE) && (size < 28 || bytes[17] == 0)
        {
            return true;
        }
        bytes = bytes.get(size.next_multiple_of(4)..).unwrap_or_default();
    }
    false
}
