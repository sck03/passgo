use crate::linux_address::Addresses;
use netlink_sys::{Socket, SocketAddr, protocols::NETLINK_ROUTE};
use std::io;
use tokio::io::unix::AsyncFd;

pub struct Source {
    events: AsyncFd<Socket>,
    changes: Changes,
}

#[derive(Default)]
struct Changes {
    addresses: Addresses,
    seeding: bool,
}

const DUMP_SEQ: u32 = 1;

impl Source {
    pub fn new() -> io::Result<Self> {
        let mut socket = Socket::new(NETLINK_ROUTE)?;
        let groups = libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV6_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_ROUTE;
        socket.bind(&SocketAddr::new(0, groups as u32))?;
        socket.set_non_blocking(true)?;
        // Subscribe before taking one local, read-only baseline. Without it a
        // lifetime refresh during the first OPEN would still cancel that OPEN.
        let mut query = [0u8; 24]; // nlmsghdr + ifaddrmsg
        query[..4].copy_from_slice(&24u32.to_ne_bytes());
        query[4..6].copy_from_slice(&libc::RTM_GETADDR.to_ne_bytes());
        query[6..8]
            .copy_from_slice(&((libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16).to_ne_bytes());
        query[8..12].copy_from_slice(&DUMP_SEQ.to_ne_bytes());
        query[16] = libc::AF_INET6 as u8;
        let seeding = socket.send_to(&query, &SocketAddr::new(0, 0), 0).ok() == Some(query.len());
        // SAFETY: the owned Socket stays open with the same fd until AsyncFd drops it.
        #[allow(unsafe_code)]
        let fd = unsafe { AsyncFd::register_with_interest(socket, tokio::io::Interest::READABLE)? };
        Ok(Self {
            events: fd,
            changes: Changes {
                seeding,
                ..Changes::default()
            },
        })
    }
    pub async fn next(&mut self) -> io::Result<()> {
        let mut buffer = [0; 8192];
        loop {
            let result = self.events.readable().await?.try_io(|fd| {
                fd.get_ref()
                    .recv_from(&mut &mut buffer[..], libc::MSG_TRUNC)
            });
            match result {
                Ok(Ok((n, from))) if from.port_number() == 0 => {
                    if n > buffer.len() {
                        self.changes = Changes::default();
                        return Ok(());
                    }
                    if self
                        .changes
                        .relevant(&buffer[..n], from.multicast_groups() != 0)
                    {
                        return Ok(());
                    }
                }
                Ok(Err(e)) if e.raw_os_error() == Some(libc::ENOBUFS) => {
                    self.changes = Changes::default();
                    return Ok(());
                }
                Ok(Err(e)) => return Err(e),
                _ => {}
            }
        }
    }
}
impl Changes {
    // Process the entire batch: a deletion after another change must not leave
    // a stale address eligible for renewal suppression.
    fn relevant(&mut self, mut bytes: &[u8], multicast: bool) -> bool {
        let mut changed = false;
        while !bytes.is_empty() {
            let Some((header, _)) = bytes.split_first_chunk::<16>() else {
                *self = Self::default();
                return true;
            };
            let size = u32::from_ne_bytes(header[..4].try_into().expect("length")) as usize;
            let Some(payload) = bytes.get(16..size) else {
                *self = Self::default();
                return true;
            };
            let kind = u16::from_ne_bytes([header[4], header[5]]);
            if i32::from(kind) == libc::NLMSG_OVERRUN {
                *self = Self::default();
                return true;
            }
            let dump = !multicast && header[8..12] == DUMP_SEQ.to_ne_bytes();
            let flags = u16::from_ne_bytes([header[6], header[7]]);
            if dump
                && (i32::from(flags) & libc::NLM_F_DUMP_INTR != 0
                    || i32::from(kind) == libc::NLMSG_ERROR)
            {
                // A failed baseline is optional. Discard any partial knowledge;
                // the first subsequent notification is a real invalidation.
                *self = Self::default();
            } else if dump && i32::from(kind) == libc::NLMSG_DONE {
                self.seeding = false;
            } else if dump && kind == libc::RTM_NEWADDR {
                if self.seeding {
                    self.addresses.seed(payload);
                }
            } else if kind == libc::RTM_NEWADDR {
                // A late dump fragment must never overwrite a live change.
                self.seeding = false;
                changed |= !self.addresses.renewal(payload);
            } else if kind == libc::RTM_DELADDR {
                *self = Self::default();
                changed = true;
            } else if matches!(kind, libc::RTM_NEWROUTE | libc::RTM_DELROUTE) {
                changed |= payload.len() < 12 || payload[1] == 0;
            }
            bytes = bytes.get(size.next_multiple_of(4)..).unwrap_or_default();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux_address::record;

    fn message(kind: u16, payload: &[u8]) -> Vec<u8> {
        let mut msg = vec![0u8; 16];
        msg[..4].copy_from_slice(&((16 + payload.len()) as u32).to_ne_bytes());
        msg[4..6].copy_from_slice(&kind.to_ne_bytes());
        msg[8..12].copy_from_slice(&DUMP_SEQ.to_ne_bytes());
        msg.extend_from_slice(payload);
        msg
    }

    fn seeded() -> Changes {
        let mut changes = Changes {
            seeding: true,
            ..Changes::default()
        };
        assert!(!changes.relevant(&message(libc::RTM_NEWADDR, &record(1)), false));
        changes
    }

    #[test]
    fn multicast_changes_win_over_late_dump_records_even_with_matching_sequence() {
        let mut changes = seeded();
        let addr = message(libc::RTM_NEWADDR, &record(1));
        assert!(!changes.relevant(&addr, true));
        let next = message(libc::RTM_NEWADDR, &record(2));
        assert!(!changes.relevant(&next, false));
        assert!(changes.relevant(&next, true));
        let mut batch = message(libc::RTM_NEWROUTE, &[0; 12]);
        batch.extend(message(libc::RTM_DELADDR, &record(1)));
        assert!(changes.relevant(&batch, true));
        assert!(!changes.relevant(&addr, false));
        assert!(changes.relevant(&addr, true));
    }

    #[test]
    fn loss_truncation_and_failed_dumps_discard_renewal_state() {
        let addr = message(libc::RTM_NEWADDR, &record(1));
        for invalid in [
            &addr[..15],
            &addr[..17],
            &message(libc::NLMSG_OVERRUN as u16, &[]),
        ] {
            let mut changes = seeded();
            assert!(changes.relevant(invalid, true));
            assert!(changes.relevant(&addr, true));
        }
        let mut interrupted = message(libc::NLMSG_DONE as u16, &[]);
        interrupted[6..8].copy_from_slice(&(libc::NLM_F_DUMP_INTR as u16).to_ne_bytes());
        for failed in [interrupted, message(libc::NLMSG_ERROR as u16, &[])] {
            let mut changes = seeded();
            assert!(!changes.relevant(&failed, false));
            assert!(changes.relevant(&addr, true));
        }
    }

    #[test]
    fn ipv4_and_default_routes_still_invalidate_but_non_default_routes_do_not() {
        let mut changes = seeded();
        let mut ipv4 = [0; 8];
        ipv4[0] = libc::AF_INET as u8;
        assert!(changes.relevant(&message(libc::RTM_NEWADDR, &ipv4), true));
        for kind in [libc::RTM_NEWROUTE, libc::RTM_DELROUTE] {
            let mut route = [0; 12];
            assert!(changes.relevant(&message(kind, &route), true));
            route[1] = 24;
            assert!(!changes.relevant(&message(kind, &route), true));
        }
    }
}
