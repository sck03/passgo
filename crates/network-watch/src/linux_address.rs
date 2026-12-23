//! Recognize only positive-lifetime renewals of a known Linux IPv6 address.
//! Netlink UAPI values here describe Linux records even in other hosts' tests.
const MAX_ADDRESSES: usize = 32;
const AF_INET6: u8 = 10;
const IFA_ADDRESS: u16 = 1;
const IFA_CACHEINFO: u16 = 6;
const IFA_FLAGS: u16 = 8;
const IFA_PROTO: u16 = 11;

#[derive(PartialEq)]
struct Address {
    header: [u8; 8], // family, prefix, flags, scope and interface index
    ip: [u8; 16],
    flags: Option<[u8; 4]>,
    protocol: Option<u8>,
    created: [u8; 4],
}

impl Address {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let (&header, mut attrs) = bytes.split_first_chunk::<8>()?;
        if header[0] != AF_INET6 || header[1] > 128 || header[4..] == [0; 4] {
            return None;
        }
        let (mut ip, mut flags, mut protocol, mut created) = (None, None, None, None);
        while !attrs.is_empty() {
            let (&[a, b, c, d], _) = attrs.split_first_chunk()?;
            let len = usize::from(u16::from_ne_bytes([a, b]));
            let value = attrs.get(4..len)?;
            match u16::from_ne_bytes([c, d]) {
                IFA_ADDRESS if ip.is_none() => ip = Some(value.try_into().ok()?),
                IFA_FLAGS if flags.is_none() => flags = Some(value.try_into().ok()?),
                IFA_PROTO if protocol.is_none() && len == 5 => protocol = Some(value[0]),
                IFA_CACHEINFO if created.is_none() && len == 20 => {
                    let preferred = u32::from_ne_bytes(value[..4].try_into().ok()?);
                    let valid = u32::from_ne_bytes(value[4..8].try_into().ok()?);
                    if preferred == 0 || preferred > valid || valid == u32::MAX {
                        return None;
                    }
                    // Keep the creation stamp. Only lifetimes and update time may differ.
                    created = Some(value[8..12].try_into().ok()?);
                }
                _ => return None, // Unknown, duplicate or malformed: invalidate as before.
            }
            attrs = attrs.get(len.next_multiple_of(4)..)?;
        }
        Some(Self {
            header,
            ip: ip?,
            flags,
            protocol,
            created: created?,
        })
    }
}

#[derive(Default)]
pub(crate) struct Addresses(Vec<Address>);

impl Addresses {
    pub(crate) fn seed(&mut self, bytes: &[u8]) {
        // A dump also contains permanent and link-local addresses. They are
        // not candidates, but must not evict the eligible entries either.
        if let Some(next) = Address::parse(bytes) {
            self.remember(next);
        }
    }

    pub(crate) fn renewal(&mut self, bytes: &[u8]) -> bool {
        let Some(next) = Address::parse(bytes) else {
            self.0.clear();
            return false;
        };
        self.remember(next)
    }

    fn remember(&mut self, next: Address) -> bool {
        if let Some(old) = self
            .0
            .iter_mut()
            .find(|a| a.ip == next.ip && a.header[4..] == next.header[4..])
        {
            let unchanged = *old == next;
            *old = next;
            return unchanged;
        }
        if self.0.len() < MAX_ADDRESSES {
            self.0.push(next);
        }
        false
    }
}

#[cfg(test)]
pub(crate) fn record(id: u8) -> Vec<u8> {
    let mut bytes = vec![AF_INET6, 64, 0, 0, 2, 0, 0, 0];
    let mut attr = |kind: u16, body: &[u8]| {
        bytes.extend_from_slice(&((4 + body.len()) as u16).to_ne_bytes());
        bytes.extend_from_slice(&kind.to_ne_bytes());
        bytes.extend_from_slice(body);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
    };
    attr(IFA_ADDRESS, &[id; 16]);
    let cache = [60u32, 120, 5, 10].map(u32::to_ne_bytes).concat();
    attr(IFA_CACHEINFO, &cache);
    attr(IFA_FLAGS, &0u32.to_ne_bytes());
    attr(IFA_PROTO, &[2]);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_positive_lifetime_updates_of_identical_addresses_are_renewals() {
        let mut addresses = Addresses::default();
        let original = record(1);
        addresses.seed(&original);
        let mut permanent = record(2);
        permanent[36..40].copy_from_slice(&u32::MAX.to_ne_bytes());
        addresses.seed(&permanent);
        let mut refreshed = original.clone();
        refreshed[32..36].copy_from_slice(&90u32.to_ne_bytes());
        refreshed[36..40].copy_from_slice(&150u32.to_ne_bytes());
        refreshed[44..48].copy_from_slice(&70u32.to_ne_bytes());
        assert!(addresses.renewal(&refreshed));
        // Family, prefix, flags, scope, interface, IP, creation, extended flags, protocol.
        for index in [0, 1, 2, 3, 4, 12, 40, 52, 60] {
            let mut next = refreshed.clone();
            next[index] ^= 1;
            let mut addresses = Addresses::default();
            addresses.seed(&original);
            assert!(!addresses.renewal(&next), "changed byte {index}");
        }
        assert!(!addresses.renewal(&permanent));
        for preferred in [0u32, 121] {
            let mut expired = original.clone();
            expired[32..36].copy_from_slice(&preferred.to_ne_bytes());
            addresses.seed(&original);
            assert!(!addresses.renewal(&expired));
            assert!(!addresses.renewal(&original), "eligibility changed");
        }
    }

    #[test]
    fn malformed_or_unrecognized_address_attributes_fail_closed() {
        let original = record(1);
        for len in 0..original.len() {
            let mut addresses = Addresses::default();
            addresses.seed(&original);
            assert!(!addresses.renewal(&original[..len]), "truncated at {len}");
        }
        for bad in [0u16, 1, 3, 5, 21, u16::MAX] {
            let mut bytes = original.clone();
            bytes[8..10].copy_from_slice(&bad.to_ne_bytes());
            assert!(Address::parse(&bytes).is_none());
        }
        for extra in [
            &original[8..28],
            &original[28..48],
            &original[48..56],
            &[4, 0, 99, 0],
        ] {
            let mut bytes = original.clone();
            bytes.extend_from_slice(extra);
            assert!(Address::parse(&bytes).is_none());
        }
    }

    #[test]
    fn saturation_never_hides_an_unknown_address_or_revives_stale_flags() {
        let mut addresses = Addresses::default();
        for id in 1..=MAX_ADDRESSES as u8 {
            assert!(!addresses.renewal(&record(id)));
        }
        assert!(!addresses.renewal(&record(253)));
        assert!(!addresses.renewal(&record(253)));
        assert_eq!(addresses.0.len(), MAX_ADDRESSES);
        assert!(addresses.renewal(&record(1)));
        let mut changed = record(1);
        changed[52] = 1;
        assert!(!addresses.renewal(&changed));
        assert!(!addresses.renewal(&record(1)));
    }
}
